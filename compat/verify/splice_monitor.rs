//! F117: dirty evidence follows the splice's output ordinals, not piece indices.
use super::{dirty, plan, slot, visit};
use slot::present;
use plan::{Piece, Source};
use vstd::prelude::*;
verus! {

proof fn isolate(word: u64, bit: u64, other: u64)
    requires bit < 64, other < 64,
    ensures ((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0),
{
    assert(((word | (1u64 << bit)) & (1u64 << other) != 0) ==
        (other == bit || word & (1u64 << other) != 0)) by (bit_vector)
        requires bit < 64u64, other < 64u64;
}

pub(super) proof fn preserve(before: Seq<u64>, after: Seq<u64>, pos: usize, other: usize)
    requires before.len() <= pos / 64 + 1, after.len() == pos / 64 + 1,
        forall|i: int| 0 <= i < pos / 64 ==> #[trigger] after[i] ==
            if i < before.len() { before[i] } else { 0u64 },
        after.last() == ((if pos / 64 < before.len() { before.last() } else { 0u64 }) |
            (1u64 << (pos % 64))),
    ensures present(after, pos), present(after, other) == (other == pos || present(before, other)),
{
    let prior = if pos / 64 < before.len() { before.last() } else { 0u64 };
    isolate(prior, (pos % 64) as u64, (pos % 64) as u64);
    assert(0u64 & (1u64 << (other % 64)) == 0) by (bit_vector);
    if other / 64 == pos / 64 {
        isolate(prior, (pos % 64) as u64, (other % 64) as u64);
        assert(other == pos <==> other % 64 == pos % 64);
        assert(after[other as int / 64] == after.last());
        assert(other / 64 < before.len() ==> before[other as int / 64] == prior);
        assert(present(after, other) == (other == pos || present(before, other)));
    } else if other / 64 < pos / 64 {
        assert(after[other as int / 64] == if other / 64 < before.len() {
            before[other as int / 64]
        } else { 0u64 });
        assert(present(after, other) == present(before, other));
    }
}

// A changed entry contributes its fsmonitor_valid flag. Raw runs refer to
// the update for the original image, which can omit trailing clean words.
pub(super) open spec fn expected(input: Seq<u64>, source: Source<bool>, offset: int) -> bool {
    match source {
        Source::Changed(valid) => !valid,
        Source::Raw(range) => dirty::bit(input, range.start + offset),
    }
}

pub(super) open spec fn ready(words: Seq<u64>, start: int) -> bool {
    &&& words.len() <= start / 64 + 1
    &&& forall|q: usize| q >= start ==> !#[trigger] slot::present(words, q)
}

proof fn equivalent(words: Seq<u64>, q: usize)
    ensures dirty::bit(words, q as int) == slot::present(words, q),
{
    if q / 64 >= words.len() {
        assert(0u64 & (1u64 << (q % 64)) == 0) by (bit_vector);
    }
}

spec fn transition(input: Seq<u64>, before: Seq<u64>, after: Seq<u64>, start: usize, s: Source<bool>) -> bool {
    let end = start + plan::width(s);
    &&& ready(after, end)
    &&& forall|q: usize| q < end ==> #[trigger] slot::present(after, q) ==
        if q < start { slot::present(before, q) } else { expected(input, s, q - start) }
}

fn relocate(input: &[u64], mut words: Vec<u64>, start: usize, s: &Source<bool>) -> (out: Vec<u64>)
    requires 0 < plan::width(*s), start + plan::width(*s) <= usize::MAX,
    ensures ready(words@, start as int) ==> transition(input@, words@, out@, start, *s),
{
    // The visitor accepts arbitrary callback states. Its reachable states
    // satisfy the stronger bound below by induction on the emitted prefix.
    if words.len() > start / 64 + 1 { return words; }
    let ghost before = words@;
    match s {
        Source::Raw(r) => {
            dirty::copy(input, &mut words, r.start, start, r.end - r.start);
            proof {
                assert forall|q: usize| #[trigger] slot::present(words@, q) ==
                    (slot::present(before, q) || start <= q < start + plan::width(*s) &&
                        expected(input@, *s, q - start)) by {
                    equivalent(before, q);
                    equivalent(words@, q);
                    assert(dirty::bit(words@, q as int) == (dirty::bit(before, q as int) ||
                        start <= q < start + (r.end - r.start) && dirty::bit(input@, r.start + q - start)));
                }
            }
        },
        Source::Changed(valid) => {
            if !*valid {
                slot::mark(&mut words, start).unwrap();
                proof {
                    assert forall|q: usize| #[trigger] slot::present(words@, q) ==
                        (q == start || slot::present(before, q)) by {
                        preserve(before, words@, start, q);
                    }
                }
            }
            assert(start / 64 <= (start + 1) / 64);
        },
    }
    words
}

spec fn next(pieces: Seq<Piece<bool>>, count: usize, n: int) -> int {
    if n < pieces.len() { pieces[n].first as int } else { count as int }
}

pub(super) open spec fn placed(input: Seq<u64>, words: Seq<u64>, piece: Piece<bool>) -> bool {
    forall|q: usize| piece.first <= q < piece.first + plan::width(piece.source) ==>
        #[trigger] slot::present(words, q) == expected(input, piece.source, q - piece.first)
}

#[verifier::prophetic]
spec fn writer<F: FnMut(Vec<u64>, usize, &Source<bool>) -> Result<Vec<u64>, ()>>(f: F, input: Seq<u64>) -> bool {
    forall|v: Vec<u64>, start: usize, s: &Source<bool>, r: Result<Vec<u64>, ()>|
        ready(v@, start as int) && #[trigger] f.ensures((v, start, s), r) ==>
            r is Ok && transition(input, v@, r->Ok_0@, start, *s)
}

spec fn prefix(pieces: Seq<Piece<bool>>, count: usize, input: Seq<u64>, words: Seq<u64>, n: int) -> bool {
    forall|j: int| 0 <= j < n ==> #[trigger] placed(input, words, pieces[j]) &&
        pieces[j].first + plan::width(pieces[j].source) <= next(pieces, count, n)
}

proof fn trace<F: FnMut(Vec<u64>, usize, &Source<bool>) -> Result<Vec<u64>, ()>>(
    pieces: Seq<Piece<bool>>, count: usize, input: Seq<u64>, f: F, initial: Vec<u64>, n: int, words: Vec<u64>)
    requires plan::valid(pieces, count), 0 <= n <= pieces.len(), initial@.len() == 0,
        writer(f, input), visit::done(pieces, n, initial, f, words),
    ensures ready(words@, next(pieces, count, n)),
        prefix(pieces, count, input, words@, n),
    decreases n,
{
    if n == 0 { return; }
    let p = pieces[n-1];
    assert(plan::cell(pieces, count, n-1));
    let prior = choose|v: Vec<u64>| visit::done(pieces, n-1, initial, f, v) &&
        #[trigger] f.ensures((v, p.first, &p.source), Ok(words));
    trace(pieces, count, input, f, initial, n-1, prior);
    assert(transition(input, prior@, words@, p.first, p.source));
    assert forall|j: int| 0 <= j < n implies #[trigger] placed(input, words@, pieces[j]) &&
        pieces[j].first + plan::width(pieces[j].source) <= next(pieces, count, n) by {
        let piece = pieces[j];
        assert(next(pieces, count, n) == p.first + plan::width(p.source));
        if j < n-1 { assert(placed(input, prior@, piece)); }
        assert forall|q: usize| piece.first <= q < piece.first + plan::width(piece.source) implies
            #[trigger] slot::present(words@, q) == expected(input, piece.source, q - piece.first) by {
            if j < n-1 { assert(q < p.first); }
        }
    }
    assert(prefix(pieces, count, input, words@, n));
}

pub(super) fn remap(pieces: &[Piece<bool>], count: usize, input: &[u64]) -> (out: Vec<u64>)
    requires plan::valid(pieces@, count),
    ensures ready(out@, count as int),
        forall|j: int| 0 <= j < pieces.len() ==> #[trigger] placed(input@, out@, pieces@[j]),
{
    let write = |v: Vec<u64>, start: usize, s: &Source<bool>| -> (r: Result<Vec<u64>, ()>)
        requires 0 < plan::width(*s), start + plan::width(*s) <= usize::MAX,
        ensures ready(v@, start as int) ==> r is Ok && transition(input@, v@, r->Ok_0@, start, *s),
    { Ok(relocate(input, v, start, s)) };
    proof {
        assert forall|v: Vec<u64>, i: int| 0 <= i < pieces.len() implies
            #[trigger] write.requires((v, pieces@[i].first, &pieces@[i].source)) by {
            assert(plan::cell(pieces@, count, i));
        }
    }
    let initial = Vec::new();
    let result = visit::visit(pieces, initial, write);
    proof {
        assert(writer(write, input@));
        match &result {
            Ok(words) => {
                trace(pieces@, count, input@, write, initial, pieces@.len() as int, *words);
            },
            Err(_) => {
                let i = choose|i: int| 0 <= i < pieces.len() && #[trigger] visit::stopped(pieces@, i, initial, write, ());
                let p = pieces@[i];
                let prior = choose|v: Vec<u64>| visit::done(pieces@, i, initial, write, v) &&
                    #[trigger] write.ensures((v, p.first, &p.source), Err(()));
                trace(pieces@, count, input@, write, initial, i, prior);
                assert(false);
            },
        }
    }
    result.unwrap()
}

// Compare the emitted bit with a logical lookup through the same piece.
// A raw lookup uses the new update, not the old index's stored flags.
fn agree(pieces: &[Piece<bool>], count: usize, input: &[u64], j: usize, q: usize)
    requires plan::valid(pieces@, count), j < pieces.len(),
        pieces@[j as int].first <= q < pieces@[j as int].first + plan::width(pieces@[j as int].source),
{
    let words = remap(pieces, count, input);
    let p = &pieces[j];
    let raw = |i: usize| -> (r: Result<bool, ()>)
        ensures r == Ok(!dirty::bit(input@, i as int)),
    {
        proof { equivalent(input@, i); }
        Ok(!slot::set(input, i))
    };
    let selected = plan::entry(p, q, raw);
    proof {
        assert(placed(input@, words@, *p));
        if let Source::Raw(r) = &p.source {
            let i = choose|i: usize| r.start <= i < r.end && i - r.start == q - p.first &&
                #[trigger] raw.ensures((i,), selected);
            assert(i == r.start + (q - p.first));
        }
        assert(selected == Ok(!expected(input@, p.source, q - p.first)));
    }
    let valid = !slot::set(&words, q);
    assert(selected == Ok(valid));
}
}
