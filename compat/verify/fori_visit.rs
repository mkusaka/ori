//! F57: ordered emission of an index splice and the first failing piece.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/splice/visit.rs"]
mod visit;
use plan::{Piece, Source};
use vstd::prelude::*;

verus! {
spec fn rows(source: Source<u32>, input: Seq<u32>) -> Seq<u32> {
    match source {
        Source::Raw(r) => input.subrange(r.start as int, r.end as int),
        Source::Changed(e) => seq![e],
    }
}

spec fn output(pieces: Seq<Piece<u32>>, i: int, input: Seq<u32>) -> Seq<u32>
    decreases i,
{
    if i <= 0 { Seq::empty() }
    else { output(pieces, i-1, input) + rows(pieces[i-1].source, input) }
}

spec fn bounded(s: Source<u32>, len: int) -> bool {
    match s {
        Source::Raw(r) => r.start < r.end <= len,
        Source::Changed(_) => true,
    }
}

#[verifier::prophetic]
spec fn writer<F: FnMut(Vec<u32>, usize, &Source<u32>) -> Result<Vec<u32>, usize>>(
    f: F, input: Seq<u32>, limit: usize,
) -> bool {
    forall|v: Vec<u32>, start: usize, s: &Source<u32>, r: Result<Vec<u32>, usize>|
        bounded(*s, input.len() as int) && v@.len() == start && #[trigger] f.ensures((v, start, s), r) ==>
        match r {
            Ok(w) => w@ == v@ + rows(*s, input) && w@.len() <= limit,
            Err(e) => e == start && limit < start + plan::width(*s),
        }
}

proof fn emitted<F: FnMut(Vec<u32>, usize, &Source<u32>) -> Result<Vec<u32>, usize>>(
    pieces: Seq<Piece<u32>>, count: usize, input: Seq<u32>, limit: usize, f: F,
    initial: Vec<u32>, i: int, state: Vec<u32>,
)
    requires plan::valid(pieces, count), 0 <= i <= pieces.len(), initial@.len() == 0,
        forall|j: int| 0 <= j < pieces.len() ==> bounded(#[trigger] pieces[j].source, input.len() as int),
        writer(f, input, limit), visit::done(pieces, i, initial, f, state),
    ensures state@ == output(pieces, i, input), state@.len() <= limit,
        state@.len() == if i < pieces.len() { pieces[i].first } else { count },
    decreases i,
{
    if i == 0 {
        if pieces.len() > 0 { assert(plan::cell(pieces, count, 0)); }
        assert(state@ =~= Seq::<u32>::empty());
    } else {
        let p = pieces[i-1];
        assert(plan::cell(pieces, count, i-1));
        let prior = choose|v: Vec<u32>| visit::done(pieces, i-1, initial, f, v) &&
            #[trigger] f.ensures((v, p.first, &p.source), Ok(state));
        emitted(pieces, count, input, limit, f, initial, i-1, prior);
        assert(bounded(p.source, input.len() as int));
        assert(rows(p.source, input).len() == plan::width(p.source));
    }
}

proof fn end_bound(pieces: Seq<Piece<u32>>, count: usize, i: int)
    requires plan::valid(pieces, count), 0 <= i < pieces.len(),
    ensures pieces[i].first + plan::width(pieces[i].source) <= count,
    decreases pieces.len() - i,
{
    assert(plan::cell(pieces, count, i));
    if i+1 < pieces.len() {
        end_bound(pieces, count, i+1);
        assert(plan::cell(pieces, count, i+1));
    }
}

fn checked(pieces: &[Piece<u32>], count: usize, input: &[u32], limit: usize) -> (r: Result<Vec<u32>, usize>)
    requires plan::valid(pieces@, count),
        forall|j: int| 0 <= j < pieces.len() ==> bounded(#[trigger] pieces@[j].source, input.len() as int),
    ensures r is Ok <==> count <= limit,
        r is Ok ==> (r->Ok_0)@ == output(pieces@, pieces.len() as int, input@) && (r->Ok_0)@.len() == count,
        r is Err ==> exists|i: int| 0 <= i < pieces.len() && r->Err_0 == (#[trigger] pieces@[i]).first &&
            r->Err_0 <= limit < r->Err_0 + plan::width(pieces@[i].source),
{
    let write = |v: Vec<u32>, start: usize, s: &Source<u32>| -> (r: Result<Vec<u32>, usize>)
        requires bounded(*s, input.len() as int),
        ensures v@.len() == start ==> match r {
            Ok(w) => w@ == v@ + rows(*s, input@) && w@.len() <= limit,
            Err(e) => e == start && limit < start + plan::width(*s),
        },
    {
        let mut out = v;
        match s {
            Source::Raw(range) => out.extend_from_slice(&input[range.start..range.end]),
            Source::Changed(e) => out.push(*e),
        }
        assert(out@ =~= v@ + rows(*s, input@));
        if out.len() > limit { Err(start) } else { Ok(out) }
    };
    let initial = Vec::new();
    let result = visit::visit(pieces, initial, write);
    proof {
        assert(writer(write, input@, limit));
        match &result {
            Ok(v) => {
                emitted(pieces@, count, input@, limit, write, initial, pieces@.len() as int, *v);
                assert(v@ == output(pieces@, pieces@.len() as int, input@));
                assert(v@.len() == count && count <= limit);
            },
            Err(e) => {
                let i = choose|i: int| 0 <= i < pieces.len() && #[trigger] visit::stopped(pieces@, i, initial, write, *e);
                let p = pieces@[i];
                let prior = choose|v: Vec<u32>| visit::done(pieces@, i, initial, write, v) &&
                    #[trigger] write.ensures((v, p.first, &p.source), Err(*e));
                emitted(pieces@, count, input@, limit, write, initial, i, prior);
                end_bound(pieces@, count, i);
                assert(*e == p.first && *e <= limit < *e + plan::width(p.source) <= count);
            },
        }
    }
    result
}

proof fn projection(pieces: Seq<Piece<u32>>, count: usize, input: Seq<u32>, i: int, j: int, n: usize)
    requires plan::valid(pieces, count), 0 <= j < i <= pieces.len(),
        forall|k: int| 0 <= k < pieces.len() ==> bounded(#[trigger] pieces[k].source, input.len() as int),
        pieces[j].first <= n < pieces[j].first + plan::width(pieces[j].source),
        output(pieces, i, input).len() == if i < pieces.len() { pieces[i].first } else { count },
    ensures n < output(pieces, i, input).len(),
        output(pieces, i, input)[n as int] == rows(pieces[j].source, input)[n - pieces[j].first],
    decreases i,
{
    let p = pieces[i-1];
    assert(plan::cell(pieces, count, i-1));
    assert(bounded(p.source, input.len() as int));
    assert(rows(p.source, input).len() == plan::width(p.source));
    assert(output(pieces, i-1, input).len() == p.first);
    if j < i-1 { projection(pieces, count, input, i-1, j, n); }
}

fn agree(pieces: &[Piece<u32>], count: usize, input: &[u32], j: usize, n: usize)
    requires plan::valid(pieces@, count), j < pieces.len(),
        forall|k: int| 0 <= k < pieces.len() ==> bounded(#[trigger] pieces@[k].source, input.len() as int),
        pieces@[j as int].first <= n < pieces@[j as int].first + plan::width(pieces@[j as int].source),
{
    let out = checked(pieces, count, input, count).unwrap();
    let p = &pieces[j];
    let lookup = |k: usize| -> (r: Result<u32, ()>)
        requires k < input.len(), ensures r == Ok(input@[k as int]),
        { Ok(input[k]) };
    let row = plan::entry(p, n, lookup).unwrap();
    proof {
        projection(pieces@, count, input@, pieces@.len() as int, j as int, n);
        assert(out@[n as int] == row);
    }
}
}
